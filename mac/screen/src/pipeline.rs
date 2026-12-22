// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Lock-free slot ring, GPU slot tracker, Metal mailbox, viewport math, and latency stats.

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

pub mod metal;
pub mod pacing;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Ord, PartialOrd)]
pub struct FrameSlotToken {
    pub generation: u32,
    pub slot: u32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceFormat {
    SdrBgra8,
    HdrPq10,
    HdrExtendedLinear16F,
}

impl SurfaceFormat {
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn from_fourcc(fourcc: u32) -> Self {
        match fourcc {
            0x5247_6841 => Self::HdrExtendedLinear16F, // 'RGhA'
            0x6c31_3072 => Self::HdrPq10,              // 'l10r'
            _ => Self::SdrBgra8,                       // 'BGRA' and default
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentRoute {
    ZeroBlitLayer,
    MetalLayer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteOverride {
    Auto,
    ForceMetal,
    ForceLayer,
}

impl RouteOverride {
    pub fn from_env_value(val: Option<&str>) -> Self {
        match val {
            Some("metal") => Self::ForceMetal,
            Some("layer") => Self::ForceLayer,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetalPresentConfig {
    pub drawables: u32,
    pub vsync: bool,
    pub metal_cursor: bool,
}

impl MetalPresentConfig {
    pub fn from_env_values(drawables: Option<&str>, vsync: Option<&str>, metal_cursor: Option<&str>) -> Self {
        Self {
            drawables: match drawables {
                Some("3") => 3,
                _ => 2,
            },
            vsync: matches!(vsync.map(str::to_ascii_lowercase).as_deref(), Some("1" | "true" | "on")),
            metal_cursor: !matches!(metal_cursor, Some("0")),
        }
    }
}

pub fn select_present_route(wait_value: u64, format: SurfaceFormat) -> PresentRoute {
    if wait_value == 0 && format != SurfaceFormat::HdrPq10 {
        PresentRoute::ZeroBlitLayer
    } else {
        PresentRoute::MetalLayer
    }
}

pub fn select_present_route_for_mode(
    wait_value: u64,
    format: SurfaceFormat,
    fullscreen: bool,
    override_mode: RouteOverride,
) -> PresentRoute {
    if format == SurfaceFormat::HdrPq10 {
        return PresentRoute::MetalLayer;
    }
    match override_mode {
        RouteOverride::ForceMetal => PresentRoute::MetalLayer,
        RouteOverride::ForceLayer => PresentRoute::ZeroBlitLayer,
        RouteOverride::Auto => {
            if fullscreen {
                PresentRoute::MetalLayer
            } else {
                select_present_route(wait_value, format)
            }
        }
    }
}

/// A broker reply belongs to just one publisher connection. A resize changes
/// the slot generation, but the publisher keeps its event across resizes.
#[derive(Default)]
pub struct FrameSync {
    pub connection: u64,
    pub imported: bool,
    pub upgrading: bool,
}

impl FrameSync {
    pub fn reset(&mut self) {
        self.connection += 1;
        self.imported = false;
        self.upgrading = false;
    }

    pub fn hello_sync(&self) -> bool {
        self.imported
    }

    pub fn import(&mut self, connection: u64, install: impl FnOnce() -> bool) {
        if self.connection == connection && !self.imported && install() {
            self.imported = true;
            self.upgrading = true;
        }
    }
}

// Only replaced contents can time out. Never age out what the layer still shows.
const RETIRE_LIMIT: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
pub struct FrameSlotRing {
    pub shown: Option<FrameSlotToken>,
    pub leaving: Option<FrameSlotToken>,
    pub waiting: Option<FrameSlotToken>,
    retired: Vec<(FrameSlotToken, Instant)>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ArrivalOutcome {
    pub present: Option<FrameSlotToken>,
    pub release: Vec<FrameSlotToken>,
    pub skipped: bool,
}

impl FrameSlotRing {
    pub fn held_count(&self) -> usize {
        usize::from(self.shown.is_some())
            + usize::from(self.leaving.is_some())
            + usize::from(self.waiting.is_some())
            + self.retired.len()
    }

    /// After committing the replacement (or clearing the layer), keep every
    /// previous slot until WindowServer is done. They can finish out of order.
    pub fn retire(&mut self, cleared: bool, now: Instant) {
        if let Some(old) = self.leaving.take() {
            self.retired.push((old, now));
        }
        if cleared && let Some(old) = self.shown.take() {
            self.retired.push((old, now));
        }
    }

    pub fn reap(
        &mut self,
        now: Instant,
        busy: impl Fn(u32) -> bool,
        mut release: impl FnMut(FrameSlotToken, bool),
    ) -> bool {
        self.retired.retain(|&(token, since)| {
            let in_use = busy(token.slot);
            if in_use && now.duration_since(since) < RETIRE_LIMIT {
                return true;
            }
            release(token, in_use);
            false
        });
        !self.retired.is_empty()
    }

    pub fn arrived(&mut self, token: FrameSlotToken, immediate: bool) -> ArrivalOutcome {
        let mut release = Vec::new();
        if let Some(old) = self.leaving.take() {
            release.push(old);
        }
        if immediate {
            if let Some(old) = self.waiting.take() {
                release.push(old);
            }
            self.leaving = self.shown;
            self.shown = Some(token);
            return ArrivalOutcome { present: Some(token), release, skipped: false };
        }
        let mut skipped = false;
        if let Some(old) = self.waiting.take() {
            release.push(old);
            skipped = true;
        }
        self.waiting = Some(token);
        ArrivalOutcome { present: None, release, skipped }
    }

    pub fn refresh(&mut self) -> (Option<FrameSlotToken>, Vec<FrameSlotToken>) {
        let mut release = Vec::new();
        if let Some(old) = self.leaving.take() {
            release.push(old);
        }
        let Some(next) = self.waiting.take() else {
            return (None, release);
        };
        self.leaving = self.shown;
        self.shown = Some(next);
        (Some(next), release)
    }

    pub fn release_leaving(&mut self) -> Option<FrameSlotToken> {
        self.leaving.take()
    }

    pub fn reset_for_new_generation(&mut self) {
        self.retired.clear();
        self.waiting = None;
        self.leaving = None;
        self.shown = None;
    }

    #[cfg(test)]
    pub fn drain_all(&mut self) -> Vec<FrameSlotToken> {
        let mut out = Vec::new();
        out.extend(self.retired.drain(..).map(|(slot, _)| slot));
        if let Some(w) = self.waiting.take() {
            out.push(w);
        }
        if let Some(l) = self.leaving.take() {
            out.push(l);
        }
        if let Some(s) = self.shown.take() {
            out.push(s);
        }
        out
    }

    #[cfg(test)]
    pub fn take_latest(&mut self) -> (Option<FrameSlotToken>, Vec<FrameSlotToken>) {
        let picked = self.waiting.or(self.shown);
        let mut out = Vec::new();
        for slot in [self.waiting.take(), self.shown.take(), self.leaving.take()].into_iter().flatten() {
            if Some(slot) != picked {
                out.push(slot);
            }
        }
        (picked, out)
    }

    #[cfg(test)]
    pub fn adopt_shown(&mut self, token: FrameSlotToken) -> Vec<FrameSlotToken> {
        let mut out = Vec::new();
        if let Some(w) = self.waiting.take()
            && w != token
        {
            out.push(w);
        }
        if let Some(l) = self.leaving.take()
            && l != token
        {
            out.push(l);
        }
        if let Some(s) = self.shown
            && s != token
        {
            out.push(s);
        }
        self.shown = Some(token);
        out
    }
}

#[derive(Debug, Default)]
pub struct GpuSlotTracker {
    pub shown: Option<FrameSlotToken>,
    in_flight: HashMap<FrameSlotToken, usize>,
}

impl GpuSlotTracker {
    pub fn held_count(&self) -> usize {
        let mut unique: BTreeSet<FrameSlotToken> = self.in_flight.keys().copied().collect();
        if let Some(s) = self.shown {
            unique.insert(s);
        }
        unique.len()
    }

    pub fn reading(&self) -> bool {
        !self.in_flight.is_empty()
    }

    pub fn begin_presenting(&mut self, token: FrameSlotToken) {
        *self.in_flight.entry(token).or_insert(0) += 1;
    }

    pub fn add_gpu_read(&mut self, token: FrameSlotToken) {
        *self.in_flight.entry(token).or_insert(0) += 1;
    }

    pub fn finish_gpu_read(&mut self, token: FrameSlotToken) -> Option<FrameSlotToken> {
        let count = self.in_flight.get_mut(&token)?;
        if *count <= 1 {
            self.in_flight.remove(&token);
            (Some(token) != self.shown).then_some(token)
        } else {
            *count -= 1;
            None
        }
    }

    /// The GPU is done with the frame in `slot` of `generation`. Metal's completion knows only
    /// those two, so the frame is found by them, whatever its size.
    pub fn finish_gpu_read_at(&mut self, generation: u32, slot: u32) -> Option<FrameSlotToken> {
        let token = self.in_flight.keys().copied().find(|t| t.generation == generation && t.slot == slot)?;
        self.finish_gpu_read(token)
    }

    pub fn finish_presenting(&mut self, token: FrameSlotToken, succeeded: bool) -> Vec<FrameSlotToken> {
        if let Some(count) = self.in_flight.get_mut(&token) {
            if *count <= 1 {
                self.in_flight.remove(&token);
            } else {
                *count -= 1;
            }
        }
        if succeeded {
            let old = self.shown.replace(token);
            if let Some(old) = old
                && old != token
                && self.in_flight.get(&old).copied().unwrap_or(0) == 0
            {
                return vec![old];
            }
            return Vec::new();
        }
        if Some(token) != self.shown && self.in_flight.get(&token).copied().unwrap_or(0) == 0 {
            vec![token]
        } else {
            Vec::new()
        }
    }

    pub fn reset_for_new_generation(&mut self) {
        self.shown = None;
        self.in_flight.clear();
    }

    pub fn drain_all(&mut self) -> Vec<FrameSlotToken> {
        let mut unique: BTreeSet<FrameSlotToken> = self.in_flight.keys().copied().collect();
        if let Some(s) = self.shown {
            unique.insert(s);
        }
        self.reset_for_new_generation();
        unique.into_iter().collect()
    }

    #[cfg(test)]
    pub fn adopt_shown(&mut self, token: FrameSlotToken) -> Vec<FrameSlotToken> {
        let old = self.shown.replace(token);
        if let Some(old) = old
            && old != token
            && self.in_flight.get(&old).copied().unwrap_or(0) == 0
        {
            vec![old]
        } else {
            Vec::new()
        }
    }

    #[cfg(test)]
    pub fn drain_all_preserving_shown(&mut self) -> (Option<FrameSlotToken>, Vec<FrameSlotToken>) {
        let kept = self.shown;
        let mut unique: BTreeSet<FrameSlotToken> = self.in_flight.keys().copied().collect();
        if let Some(k) = kept {
            unique.remove(&k);
        }
        self.reset_for_new_generation();
        (kept, unique.into_iter().collect())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingMetalFrame {
    pub token: FrameSlotToken,
    pub host_time: u64,
    pub signal_value: u64,
    pub stream: u64,
    pub sequence: u64,
}

#[derive(Debug, Default)]
pub struct MetalPresentMailbox {
    pub pending: Option<PendingMetalFrame>,
    pub draining: bool,
}

impl MetalPresentMailbox {
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn enqueue(&mut self, frame: PendingMetalFrame) -> (Option<FrameSlotToken>, bool) {
        let superseded = self.pending.map(|f| f.token);
        self.pending = Some(frame);
        if self.draining {
            (superseded, false)
        } else {
            self.draining = true;
            (superseded, true)
        }
    }

    pub fn take_next(&mut self) -> Option<PendingMetalFrame> {
        let Some(next) = self.pending.take() else {
            self.draining = false;
            return None;
        };
        Some(next)
    }

    pub fn clear_pending(&mut self) -> Option<FrameSlotToken> {
        self.pending.take().map(|f| f.token)
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AspectViewport {
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
}

#[cfg(test)]
impl AspectViewport {
    pub fn fit(picture_width: i32, picture_height: i32, drawable_width: i32, drawable_height: i32) -> Self {
        if picture_width <= 0 || picture_height <= 0 || drawable_width <= 0 || drawable_height <= 0 {
            return Self {
                origin_x: 0.0,
                origin_y: 0.0,
                width: f64::from(drawable_width.max(0)),
                height: f64::from(drawable_height.max(0)),
            };
        }
        let pw = f64::from(picture_width);
        let ph = f64::from(picture_height);
        let dw = f64::from(drawable_width);
        let dh = f64::from(drawable_height);
        let scale = (dw / pw).min(dh / ph);
        let width = pw * scale;
        let height = ph * scale;
        Self { origin_x: (dw - width) * 0.5, origin_y: (dh - height) * 0.5, width, height }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Timebase {
    pub numer: u32,
    pub denom: u32,
}

impl Timebase {
    #[cfg(any(test, not(target_os = "macos")))]
    pub const fn identity() -> Self {
        Self { numer: 1, denom: 1 }
    }

    #[cfg(target_os = "macos")]
    pub fn host() -> Self {
        #[repr(C)]
        struct MachTimebaseInfo {
            numer: u32,
            denom: u32,
        }
        unsafe extern "C" {
            fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::kern_return_t;
        }
        let mut info = MachTimebaseInfo { numer: 0, denom: 0 };
        unsafe { mach_timebase_info(&mut info) };
        Self { numer: info.numer, denom: info.denom }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn host() -> Self {
        Self::identity()
    }
}

#[derive(Debug, Default)]
pub struct CommitLatencyStats {
    samples_us: Vec<u64>,
}

impl CommitLatencyStats {
    const MAX_SAMPLES: usize = 1024;

    pub fn microseconds(start_ticks: u64, end_ticks: u64, tb: Timebase) -> Option<u64> {
        if start_ticks == 0 || end_ticks < start_ticks || tb.denom == 0 {
            return None;
        }
        let delta = u128::from(end_ticks - start_ticks);
        let total_ns = (delta * u128::from(tb.numer)) / u128::from(tb.denom);
        Some((total_ns / 1000) as u64)
    }

    pub fn record(&mut self, host_time: u64, committed_at: u64, tb: Timebase) {
        if self.samples_us.len() >= Self::MAX_SAMPLES {
            return;
        }
        if let Some(us) = Self::microseconds(host_time, committed_at, tb) {
            self.samples_us.push(us);
        }
    }

    pub fn take_summary(&mut self) -> Option<String> {
        if self.samples_us.is_empty() {
            return None;
        }
        self.samples_us.sort_unstable();
        let n = self.samples_us.len();
        let p50 = self.samples_us[n / 2];
        let p95 = self.samples_us[(n * 95 / 100).min(n - 1)];
        let max = self.samples_us[n - 1];
        self.samples_us.clear();
        Some(format!("commit p50 {p50}us p95 {p95}us max {max}us"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentLatencySnapshot {
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
    pub max_us: Option<u64>,
    pub samples: usize,
    pub comp_skipped: usize,
}

impl PresentLatencySnapshot {
    pub fn summary(&self) -> String {
        match (self.p50_us, self.p95_us, self.max_us) {
            (Some(p50), Some(p95), Some(max)) if self.comp_skipped > 0 => {
                format!("present p50 {p50}us p95 {p95}us max {max}us comp_skipped {}", self.comp_skipped)
            }
            (Some(p50), Some(p95), Some(max)) => format!("present p50 {p50}us p95 {p95}us max {max}us"),
            _ => format!("comp_skipped {}", self.comp_skipped),
        }
    }
}

#[derive(Debug, Default)]
pub struct PresentLatencyStats {
    samples_us: Vec<u64>,
    compositor_skipped: usize,
}

impl PresentLatencyStats {
    const MAX_SAMPLES: usize = 1024;

    pub fn host_ticks_to_media_secs(ticks: u64, tb: Timebase) -> Option<f64> {
        if ticks == 0 || tb.denom == 0 {
            return None;
        }
        let ratio = f64::from(tb.numer) / f64::from(tb.denom);
        Some((ticks as f64 * ratio) / 1_000_000_000.0)
    }

    pub fn record(&mut self, host_time: u64, presented_secs: f64, tb: Timebase) {
        if !presented_secs.is_finite() {
            return;
        }
        if presented_secs <= 0.0 {
            self.compositor_skipped += 1;
            return;
        }
        if self.samples_us.len() >= Self::MAX_SAMPLES {
            return;
        }
        if let Some(start_sec) = Self::host_ticks_to_media_secs(host_time, tb) {
            let delta_us = if presented_secs >= start_sec {
                ((presented_secs - start_sec) * 1_000_000.0).round() as u64
            } else {
                0
            };
            self.samples_us.push(delta_us);
        }
    }

    pub fn take_snapshot(&mut self) -> Option<PresentLatencySnapshot> {
        if self.samples_us.is_empty() && self.compositor_skipped == 0 {
            return None;
        }
        let skipped = self.compositor_skipped;
        self.compositor_skipped = 0;
        if self.samples_us.is_empty() {
            return Some(PresentLatencySnapshot {
                p50_us: None,
                p95_us: None,
                max_us: None,
                samples: 0,
                comp_skipped: skipped,
            });
        }
        self.samples_us.sort_unstable();
        let n = self.samples_us.len();
        let p50 = self.samples_us[n / 2];
        let p95 = self.samples_us[(n * 95 / 100).min(n - 1)];
        let max = self.samples_us[n - 1];
        self.samples_us.clear();
        Some(PresentLatencySnapshot {
            p50_us: Some(p50),
            p95_us: Some(p95),
            max_us: Some(max),
            samples: n,
            comp_skipped: skipped,
        })
    }

    #[cfg(test)]
    pub fn take_summary(&mut self) -> Option<String> {
        self.take_snapshot().map(|s| s.summary())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(slot: u32, generation: u32) -> FrameSlotToken {
        FrameSlotToken { generation, slot, width: 1920, height: 1080 }
    }

    #[test]
    fn route_prefers_zero_blit_layer_when_wait_zero_and_not_pq10() {
        assert_eq!(select_present_route(0, SurfaceFormat::SdrBgra8), PresentRoute::ZeroBlitLayer);
        assert_eq!(select_present_route(0, SurfaceFormat::HdrExtendedLinear16F), PresentRoute::ZeroBlitLayer);
        assert_eq!(select_present_route(0, SurfaceFormat::HdrPq10), PresentRoute::MetalLayer);
        assert_eq!(select_present_route(42, SurfaceFormat::SdrBgra8), PresentRoute::MetalLayer);
        assert_eq!(select_present_route(7, SurfaceFormat::HdrExtendedLinear16F), PresentRoute::MetalLayer);
    }

    #[test]
    fn fullscreen_uses_metal_for_direct_to_display_and_config_defaults_to_two_drawables() {
        assert_eq!(
            select_present_route_for_mode(0, SurfaceFormat::SdrBgra8, true, RouteOverride::Auto),
            PresentRoute::MetalLayer
        );
        assert_eq!(
            select_present_route_for_mode(0, SurfaceFormat::SdrBgra8, false, RouteOverride::Auto),
            PresentRoute::ZeroBlitLayer
        );
        assert_eq!(
            select_present_route_for_mode(0, SurfaceFormat::SdrBgra8, false, RouteOverride::ForceMetal),
            PresentRoute::MetalLayer
        );
        assert_eq!(
            select_present_route_for_mode(0, SurfaceFormat::SdrBgra8, true, RouteOverride::ForceLayer),
            PresentRoute::ZeroBlitLayer
        );
        assert_eq!(
            select_present_route_for_mode(0, SurfaceFormat::HdrPq10, false, RouteOverride::ForceLayer),
            PresentRoute::MetalLayer
        );
        let default_cfg = MetalPresentConfig::from_env_values(None, None, None);
        assert_eq!(default_cfg, MetalPresentConfig { drawables: 2, vsync: false, metal_cursor: true });
        let custom_cfg = MetalPresentConfig::from_env_values(Some("3"), Some("1"), Some("0"));
        assert_eq!(custom_cfg, MetalPresentConfig { drawables: 3, vsync: true, metal_cursor: false });
    }

    #[test]
    fn plain_hello_until_import_and_no_event_across_reconnect() {
        let mut sync = FrameSync::default();
        let first = sync.connection;
        assert!(!sync.hello_sync());
        sync.import(first, || false);
        assert!(!sync.hello_sync());
        sync.import(first, || true);
        assert!(sync.upgrading && sync.hello_sync());
        sync.import(first, || panic!("duplicate reply"));
        sync.reset();
        sync.import(first, || panic!("late reply"));
        assert!(!sync.upgrading && !sync.hello_sync());
    }

    #[test]
    fn retired_slots_finish_independently_and_the_current_one_never_expires() {
        let now = Instant::now();
        let mut ring = FrameSlotRing::default();
        for i in 0..4 {
            assert!(ring.arrived(token(i, 1), true).release.is_empty());
            ring.retire(false, now);
        }
        assert_eq!(ring.held_count(), 4);
        let mut released = Vec::new();
        assert!(ring.reap(now, |i| i != 1, |t, expired| released.push((t.slot, expired))));
        assert_eq!(released, [(1, false)]);
        assert!(!ring.reap(now + RETIRE_LIMIT, |i| i == 0, |t, expired| released.push((t.slot, expired))));
        assert_eq!(released, [(1, false), (0, true), (2, false)]);
        assert_eq!(ring.held_count(), 1);
        assert_eq!(ring.shown, Some(token(3, 1)));
        ring.retire(true, now);
        assert!(!ring.reap(now, |_| false, |t, expired| assert_eq!((t.slot, expired), (3, false))));
        assert_eq!(ring.held_count(), 0);
    }

    #[test]
    fn resize_forgets_old_retirements() {
        let mut ring = FrameSlotRing::default();
        ring.arrived(token(0, 1), true);
        ring.retire(true, Instant::now());
        ring.reset_for_new_generation();
        assert!(!ring.reap(Instant::now(), |_| false, |_, _| panic!("old generation")));
    }

    #[test]
    fn immediate_mode_presents_without_skipping_and_caps_held_at_two() {
        let mut ring = FrameSlotRing::default();

        let first = ring.arrived(token(0, 1), true);
        assert_eq!(first, ArrivalOutcome { present: Some(token(0, 1)), release: vec![], skipped: false });
        assert_eq!(ring.held_count(), 1);

        let second = ring.arrived(token(1, 1), true);
        assert_eq!(second, ArrivalOutcome { present: Some(token(1, 1)), release: vec![], skipped: false });
        assert_eq!(ring.held_count(), 2);

        let third = ring.arrived(token(2, 1), true);
        assert_eq!(
            third,
            ArrivalOutcome { present: Some(token(2, 1)), release: vec![token(0, 1)], skipped: false }
        );
        assert_eq!(ring.held_count(), 2);
        assert_eq!(ring.shown, Some(token(2, 1)));
        assert_eq!(ring.leaving, Some(token(1, 1)));

        assert_eq!(ring.release_leaving(), Some(token(1, 1)));
        assert_eq!(ring.release_leaving(), None);
        assert_eq!(ring.held_count(), 1);
    }

    #[test]
    fn hidden_layer_keeps_current_and_latest_until_visible() {
        let mut ring = FrameSlotRing::default();
        ring.arrived(token(0, 1), true);
        ring.arrived(token(1, 1), false);
        assert_eq!(ring.arrived(token(2, 1), false).release, [token(1, 1)]);
        assert_eq!(ring.shown, Some(token(0, 1)));
        assert_eq!(ring.held_count(), 2);
        assert_eq!(ring.refresh(), (Some(token(2, 1)), vec![]));
        ring.retire(false, Instant::now());
        assert!(ring.reap(Instant::now(), |_| true, |_, _| panic!("still in use")));
        assert_eq!(ring.shown, Some(token(2, 1)));
    }

    #[test]
    fn idle_mode_replaces_waiting_and_drains_cleanly() {
        let mut ring = FrameSlotRing::default();
        let a = ring.arrived(token(0, 1), false);
        assert_eq!(a, ArrivalOutcome { present: None, release: vec![], skipped: false });

        let b = ring.arrived(token(1, 1), false);
        assert_eq!(b, ArrivalOutcome { present: None, release: vec![token(0, 1)], skipped: true });

        let (present, rel) = ring.refresh();
        assert_eq!(present, Some(token(1, 1)));
        assert!(rel.is_empty());
        assert_eq!(ring.held_count(), 1);
        assert_eq!(ring.drain_all(), vec![token(1, 1)]);
        assert_eq!(ring.held_count(), 0);
    }

    #[test]
    fn new_generation_clears_without_releasing_old() {
        let mut ring = FrameSlotRing::default();
        ring.arrived(token(0, 1), true);
        ring.arrived(token(1, 1), true);
        assert_eq!(ring.held_count(), 2);
        ring.reset_for_new_generation();
        assert_eq!(ring.held_count(), 0);
        assert!(ring.drain_all().is_empty());
    }

    #[test]
    fn commit_latency_and_aspect_viewport() {
        let mut stats = CommitLatencyStats::default();
        assert_eq!(stats.take_summary(), None);
        stats.record(1000, 1000, Timebase::identity());
        assert_eq!(stats.take_summary().as_deref(), Some("commit p50 0us p95 0us max 0us"));
        assert_eq!(stats.take_summary(), None);

        assert_eq!(
            AspectViewport::fit(1920, 1080, 1920, 1080),
            AspectViewport { origin_x: 0.0, origin_y: 0.0, width: 1920.0, height: 1080.0 }
        );
        assert_eq!(
            AspectViewport::fit(1920, 1080, 1920, 1200),
            AspectViewport { origin_x: 0.0, origin_y: 60.0, width: 1920.0, height: 1080.0 }
        );
        assert_eq!(
            AspectViewport::fit(1920, 1080, 2560, 1080),
            AspectViewport { origin_x: 320.0, origin_y: 0.0, width: 1920.0, height: 1080.0 }
        );
        assert_eq!(
            AspectViewport::fit(0, 1080, 800, 600),
            AspectViewport { origin_x: 0.0, origin_y: 0.0, width: 800.0, height: 600.0 }
        );
    }

    #[test]
    fn present_latency_and_gpu_slot_tracker_and_mailbox() {
        let tb = Timebase::identity();
        let mut pstats = PresentLatencyStats::default();
        assert_eq!(pstats.take_summary(), None);
        let ticks = 10_000_000_u64;
        let start_sec = PresentLatencyStats::host_ticks_to_media_secs(ticks, tb).unwrap();
        pstats.record(ticks, start_sec + 0.002, tb);
        pstats.record(ticks, 0.0, tb);
        assert_eq!(
            pstats.take_summary().as_deref(),
            Some("present p50 2000us p95 2000us max 2000us comp_skipped 1")
        );

        let mut tracker = GpuSlotTracker::default();
        tracker.begin_presenting(token(0, 1));
        tracker.add_gpu_read(token(0, 1));
        assert!(tracker.finish_presenting(token(0, 1), true).is_empty());
        assert_eq!(tracker.held_count(), 1);

        tracker.begin_presenting(token(1, 1));
        tracker.add_gpu_read(token(1, 1));
        assert!(tracker.finish_presenting(token(1, 1), true).is_empty());
        assert_eq!(tracker.held_count(), 2);
        assert_eq!(tracker.finish_gpu_read(token(0, 1)), Some(token(0, 1)));
        assert_eq!(tracker.finish_gpu_read(token(1, 1)), None);
        assert_eq!(tracker.held_count(), 1);
        assert_eq!(tracker.drain_all(), vec![token(1, 1)]);

        // Metal's completion knows the slot and generation, not the size: the frame is still let go.
        let mut tracker = GpuSlotTracker::default();
        for slot in 0..3 {
            tracker.begin_presenting(token(slot, 1));
            tracker.add_gpu_read(token(slot, 1));
            tracker.finish_presenting(token(slot, 1), true);
        }
        assert_eq!(tracker.held_count(), 3);
        assert_eq!(tracker.finish_gpu_read_at(1, 0), Some(token(0, 1)));
        assert_eq!(tracker.finish_gpu_read_at(1, 1), Some(token(1, 1)));
        assert_eq!(tracker.finish_gpu_read_at(1, 2), None);
        assert_eq!(tracker.finish_gpu_read_at(1, 7), None);
        assert_eq!(tracker.held_count(), 1);

        let mut mailbox = MetalPresentMailbox::default();
        let f0 =
            PendingMetalFrame { token: token(0, 1), host_time: 10, signal_value: 1, stream: 1, sequence: 1 };
        let f1 =
            PendingMetalFrame { token: token(1, 1), host_time: 20, signal_value: 2, stream: 1, sequence: 2 };
        let (sup, drain) = mailbox.enqueue(f0);
        assert!(sup.is_none() && drain);
        let (sup, drain) = mailbox.enqueue(f1);
        assert_eq!(sup, Some(token(0, 1)));
        assert!(!drain);
        assert_eq!(mailbox.take_next(), Some(f1));
        assert_eq!(mailbox.take_next(), None);
        assert!(!mailbox.draining);
    }

    #[test]
    fn handoff_preserves_latest_shown_slot() {
        let mut ring = FrameSlotRing::default();
        ring.arrived(token(0, 1), false);
        ring.refresh();
        ring.arrived(token(1, 1), false);
        let (latest, rel) = ring.take_latest();
        assert_eq!(latest, Some(token(1, 1)));
        assert_eq!(rel, vec![token(0, 1)]);
        assert_eq!(ring.held_count(), 0);

        let mut tracker = GpuSlotTracker::default();
        assert!(tracker.adopt_shown(token(1, 1)).is_empty());
        assert_eq!(tracker.adopt_shown(token(2, 1)), vec![token(1, 1)]);
        tracker.add_gpu_read(token(2, 1));
        tracker.add_gpu_read(token(3, 1));
        let (kept, drain_rel) = tracker.drain_all_preserving_shown();
        assert_eq!(kept, Some(token(2, 1)));
        assert_eq!(drain_rel, vec![token(3, 1)]);
        assert_eq!(tracker.finish_gpu_read(token(2, 1)), None);

        ring.arrived(token(0, 1), false);
        assert_eq!(ring.adopt_shown(token(2, 1)), vec![token(0, 1)]);
        assert_eq!(ring.shown, Some(token(2, 1)));
        assert_eq!(ring.held_count(), 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_pass_rejects_signal_without_an_event() {
        unsafe extern "C" {
            fn gh_screen_test_missing_event() -> libc::c_int;
        }
        assert_eq!(unsafe { gh_screen_test_missing_event() }, 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_rgha_edr_and_metal_configuration_passes() {
        unsafe extern "C" {
            fn gh_screen_test_rgha_edr_and_metal() -> libc::c_int;
        }
        assert_eq!(unsafe { gh_screen_test_rgha_edr_and_metal() }, 0);
    }
}
