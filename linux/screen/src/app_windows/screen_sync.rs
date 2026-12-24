//! Guest virtual screen sizing (`Request::Can`, `Request::Screen`, `GuestSizer`) for multi-window
//! `app_windows`, matching the GTK viewer's screen growth/shrink policy so multiple Windows apps
//! pack side-by-side instead of overflowing and closing earlier windows.

use super::hub::AppWindowsHub;
use super::plan::scale_to_follow;
use crate::session::window_size::{largest_at, stepped_width};
use guesthouse_app_core::app_windows::{Request, Size};
use std::time::Instant;

/// Tracked physical dimensions, scale, and refresh rate of a `wl_output`.
#[derive(Debug, Clone)]
pub struct OutputInfo {
    pub wl: wayland_client::protocol::wl_output::WlOutput,
    pub scale: i32,
    pub refresh_mhz: u32,
    pub mode_w: i32,
    pub mode_h: i32,
}

impl AppWindowsHub {
    /// Largest monitor physical pixel size (rounded even), falling back to 1920x1080.
    pub(super) fn screen_floor(&self) -> Size {
        self.outputs
            .values()
            .filter(|o| o.mode_w > 0 && o.mode_h > 0)
            .map(|o| Size { w: o.mode_w & !1, h: o.mode_h & !1 })
            .max_by_key(|s| i64::from(s.w) * i64::from(s.h))
            .unwrap_or(Size { w: 1920, h: 1080 })
    }

    /// Tells the Windows helper what this host supports (`Can`), the floor/ceiling screen bounds
    /// (`Screen`), and asks the guest display driver (`GuestSizer`) to grow or shrink the virtual
    /// screen whenever the packed windows need a different size.
    pub(super) fn follow_screen(&mut self) {
        if !self.can_said {
            self.can_said = true;
            self.send_request(Request::Can { maximize: true });
        }
        let floor = self.screen_floor();
        let (need, screen) = {
            let model = self.link.client.model();
            (model.need(), model.screen())
        };
        let height = need.map_or(screen.h.max(floor.h), |n| n.h);
        let (most_w, most_h) =
            largest_at(self.machine.refresh_hz, floor.w.max(0) as u32, height.max(0) as u32);
        let ceiling = Size { w: most_w as i32, h: most_h as i32 };
        if self.screen_said != Some((floor, ceiling)) {
            self.screen_said = Some((floor, ceiling));
            self.log(&format!(
                "app windows: the guest's screen may be from {}x{} to {}x{}",
                floor.w, floor.h, ceiling.w, ceiling.h
            ));
            self.send_request(Request::Screen { floor, ceiling });
        }
        let step =
            |width: i32| stepped_width(width.max(0) as u32, floor.w.max(0) as u32, ceiling.w.max(0) as u32);
        let stepped_need = need.map(|n| Size { w: step(n.w) as i32, ..n });
        let Some(size) = self.size_follow.look(stepped_need, screen, self.dragging, Instant::now()) else {
            return;
        };
        self.log(&format!("app windows: the guest's windows need a screen of {}x{}", size.w, size.h));
        if let Some(sizer) = &self.sizer {
            let (w, h) = sizer.ask((size.w.max(0) as u32, size.h.max(0) as u32));
            self.log(&format!("app windows: the guest's screen is asked to be {w}x{h}"));
        }
    }

    pub(super) fn tick_views(&mut self) {
        let now = Instant::now();
        let guest_scale = self.link.client.model().scale_percent();
        let scale_pending = self.scale_follow.pending(guest_scale, now);
        let mut reqs = Vec::new();
        let mut parent_resizes = Vec::new();
        for (&sid, view) in &mut self.views {
            let (req, resize) = view.keep_size(scale_pending);
            if let Some(req) = req {
                reqs.push(req);
            }
            if let Some((w, h)) = resize {
                parent_resizes.push((sid, w, h));
            }
        }
        if let Some(comp) = self.compositor.clone() {
            let qh = self.qh.clone();
            for (sid, w, h) in parent_resizes {
                if let Some(view) = self.views.get_mut(&sid) {
                    view.resize_parent(w, h, &comp, &qh);
                }
                self.redraw_view(sid);
            }
        }
        for req in reqs {
            self.send_request(req);
        }
        let focused_scale = self.focused_surface.and_then(|sid| self.views.get(&sid)).map(|v| v.scale);
        let all_scales: Vec<f64> = self.views.values().map(|v| v.scale).collect();
        let largest_mon = self
            .outputs
            .values()
            .map(|o| f64::from(o.scale))
            .fold(None, |a: Option<f64>, b| Some(a.map_or(b, |x| x.max(b))));
        let offered = self.link.client.model().steps().unwrap_or(&[]).to_vec();
        if let Some(scale) = scale_to_follow(focused_scale, &all_scales, largest_mon)
            && let Some(pct) = self.scale_follow.look(Some(scale), guest_scale, &offered, now)
        {
            let hold = pct != guest_scale && self.views.values().any(|view| view.committed);
            let n = self.send_request(Request::Scale { percent: pct });
            // The windows that are open keep their pictures until the helper has laid them out anew.
            if hold {
                self.between.scale_asked(n, self.link.client.model().seq(), now);
            }
        }
    }
}
