// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Intervals between distinct rmframes pictures actually presented by one Metal viewer.
//!
//! With `--print-stats` the viewer reports nearest-rank percentiles per tick.
//! `--present-jsonl` reserves stdout for individual intervals and moves text
//! statistics to stderr. The interval ends at Metal's presentedTime, rounded
//! from host seconds to ns (mach_absolute_time, CLOCK_UPTIME_RAW on macOS).
//! Use a capture from the same boot. The viewer ID is the process ID and the
//! frame ID pairs a local stream number with the publisher's sequence.

use std::cmp::Reverse;
use std::io::{self, Write};

// Like the latency samples, bounded even if the statistics thread stalls.
const MAX_SAMPLES: usize = 1024;
const NS_PER_MS: u64 = 1_000_000;

#[derive(Clone, Copy)]
struct Sample {
    stream: u64,
    frame_id: u64,
    t_mono_ns: u64,
}

#[derive(Default)]
struct Batch {
    samples: Vec<Sample>,
    overflow: usize,
}

impl Batch {
    fn new() -> Self {
        Self { samples: Vec::with_capacity(MAX_SAMPLES), overflow: 0 }
    }
}

/// Written under the existing frame lock. A new publisher can reuse both the
/// generation and sequence of one whose drawables are still in flight.
pub struct Presentations {
    stream: u64,
    pending: Batch,
}

impl Presentations {
    pub fn new(enabled: bool) -> Self {
        Self { stream: 0, pending: if enabled { Batch::new() } else { Batch::default() } }
    }

    pub fn stream(&self) -> u64 {
        self.stream
    }

    pub fn restart(&mut self) {
        self.stream += 1;
    }

    pub fn record(&mut self, stream: u64, frame_id: u64, presented_secs: f64) {
        // Sequence zero is a local redraw. Metal reports zero time for a skipped drawable.
        if stream != self.stream || frame_id == 0 {
            return;
        }
        let ns = (presented_secs * 1_000_000_000.0).round();
        if !(1.0..u64::MAX as f64).contains(&ns) {
            return;
        }
        if self.pending.samples.len() == MAX_SAMPLES {
            self.pending.overflow += 1;
            return;
        }
        self.pending.samples.push(Sample { stream, frame_id, t_mono_ns: ns as u64 });
    }
}

/// The previous presentation survives a reporting tick, including an empty one.
pub struct Intervals {
    ready: Batch,
    previous: Option<Sample>,
    durations: Vec<u64>,
}

impl Intervals {
    pub fn new() -> Self {
        Self { ready: Batch::new(), previous: None, durations: Vec::with_capacity(MAX_SAMPLES) }
    }

    pub fn swap(&mut self, source: &mut Presentations) {
        std::mem::swap(&mut self.ready, &mut source.pending);
    }

    pub fn report(
        &mut self,
        viewer_id: u32,
        mut jsonl: Option<&mut impl Write>,
    ) -> io::Result<Option<String>> {
        let overflow = std::mem::take(&mut self.ready.overflow);
        let mut previous = self.previous.take();
        let mut late = 0;
        let ns = &mut self.durations;
        ns.clear();
        // Callbacks can arrive out of order. At a shared presentation time
        // only the newest picture can advance the baseline.
        self.ready.samples.sort_unstable_by_key(|s| (s.stream, s.t_mono_ns, Reverse(s.frame_id)));
        for sample in self.ready.samples.drain(..) {
            let Some(last) = previous.filter(|last| last.stream == sample.stream) else {
                previous = Some(sample);
                continue;
            };
            if sample.frame_id == last.frame_id {
                continue;
            }
            if sample.frame_id < last.frame_id || sample.t_mono_ns <= last.t_mono_ns {
                late += 1;
                continue;
            }
            let delta = sample.t_mono_ns - last.t_mono_ns;
            previous = Some(sample);
            ns.push(delta);
            if let Some(out) = &mut jsonl {
                writeln!(
                    out,
                    r#"{{"event":"viewer_present","t_mono_ns":{},"frame_id":"{}:{}","interval_ms":{:.6},"viewer_id":{viewer_id}}}"#,
                    sample.t_mono_ns,
                    sample.stream,
                    sample.frame_id,
                    ms(delta)
                )?;
            }
        }
        // Don't turn the measurement's own missing samples into a long frame.
        if overflow == 0 {
            self.previous = previous;
        }
        if let Some(out) = jsonl {
            out.flush()?;
        }
        let n = ns.len();
        if n == 0 && late == 0 && overflow == 0 {
            return Ok(None);
        }
        let mut line =
            format!("viewer_intervals viewer_id={viewer_id} n={n} late={late} overflow={overflow}");
        if n > 0 {
            ns.sort_unstable();
            let at = |p: usize| ms(ns[(n * p).div_ceil(100) - 1]);
            let over = |limit: u64| n - ns.partition_point(|&v| v <= limit * NS_PER_MS);
            line.push_str(&format!(
                " p50_ms={:.3} p95_ms={:.3} p99_ms={:.3} max_ms={:.3} over_33_ms={} over_50_ms={}",
                at(50),
                at(95),
                at(99),
                ms(ns[n - 1]),
                over(33),
                over(50)
            ));
        }
        Ok(Some(line))
    }
}

fn ms(ns: u64) -> f64 {
    ns as f64 / NS_PER_MS as f64
}

/// Formats a `viewer_display` JSONL event recording Direct-to-Display readiness,
/// drawable/VSync pacing config, Metal-pass cursor status, and `presentedTime`
/// latency percentiles alongside `viewer_present` intervals.
#[allow(clippy::too_many_arguments)]
pub fn write_display_jsonl(
    out: &mut impl Write,
    t_mono_ns: u64,
    viewer_id: u32,
    ready: bool,
    fullscreen: bool,
    metal_active: bool,
    opaque: bool,
    edr_active: bool,
    edr_headroom: f32,
    edr_potential: f32,
    scale_1to1: bool,
    visible_overlays: u32,
    drawables: u32,
    vsync: bool,
    metal_cursor: bool,
    present: Option<super::PresentLatencySnapshot>,
) -> io::Result<()> {
    let edr_headroom = if edr_headroom.is_finite() { edr_headroom } else { 1.0 };
    let edr_potential = if edr_potential.is_finite() { edr_potential } else { 1.0 };
    write!(
        out,
        r#"{{"event":"viewer_display","t_mono_ns":{t_mono_ns},"viewer_id":{viewer_id},"direct_display_ready":{ready},"fullscreen":{fullscreen},"metal_active":{metal_active},"opaque":{opaque},"edr_active":{edr_active},"edr_headroom":{edr_headroom:.2},"edr_potential":{edr_potential:.2},"scale_1to1":{scale_1to1},"visible_overlays":{visible_overlays},"drawables":{drawables},"vsync":{vsync},"metal_cursor":{metal_cursor}"#
    )?;
    if let Some(p) = present {
        if let (Some(p50), Some(p95), Some(max)) = (p.p50_us, p.p95_us, p.max_us) {
            write!(
                out,
                r#","present_p50_us":{p50},"present_p95_us":{p95},"present_max_us":{max},"present_samples":{},"comp_skipped":{}"#,
                p.samples, p.comp_skipped
            )?;
        } else {
            write!(out, r#","present_samples":0,"comp_skipped":{}"#, p.comp_skipped)?;
        }
    }
    writeln!(out, "}}")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_intervals() {
        let mut frames = Presentations::new(true);
        let mut intervals = Intervals::new();
        let mut trace = Vec::new();
        frames.restart();
        let stream = frames.stream();
        frames.record(stream, 1, 1.0);
        intervals.swap(&mut frames);
        assert_eq!(intervals.report(7, Some(&mut trace)).unwrap(), None);
        assert!(trace.is_empty());

        // 60 Hz with six refresh periods from frame 30 to 31. One duplicate
        // and a layout redraw inside that gap must not shorten it.
        let at = |id: u64| 1.0 + (id - 1 + if id >= 31 { 5 } else { 0 }) as f64 / 60.0;
        for id in 2..=30 {
            frames.record(stream, id, at(id));
        }
        frames.record(stream, 30, 1.500);
        frames.record(stream, 0, 1.550);
        for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::MAX] {
            frames.record(stream, 31, invalid);
        }
        frames.record(stream, 32, at(32));
        frames.record(stream, 31, at(31));
        for id in 33..=61 {
            frames.record(stream, id, at(id));
        }
        intervals.swap(&mut frames);
        let summary = intervals.report(7, Some(&mut trace)).unwrap().unwrap();
        let trace = String::from_utf8(trace).unwrap();
        println!("{summary}\n{trace}");
        assert_eq!(
            summary,
            "viewer_intervals viewer_id=7 n=60 late=0 overflow=0 p50_ms=16.667 p95_ms=16.667 \
             p99_ms=100.000 max_ms=100.000 over_33_ms=1 over_50_ms=1"
        );
        assert_eq!(trace.lines().count(), 60);
        assert!(trace.contains(
            r#"{"event":"viewer_present","t_mono_ns":1583333333,"frame_id":"1:31","interval_ms":100.000000,"viewer_id":7}"#
        ));

        // Across reports neither a late ID nor a regressing time may move
        // the baseline. A restarted publisher can immediately reuse IDs.
        intervals.swap(&mut frames);
        assert_eq!(intervals.report(7, None::<&mut io::Sink>).unwrap(), None);
        frames.record(stream, 60, at(61) + 0.001);
        frames.record(stream, 62, at(61) - 0.001);
        frames.record(stream, 63, at(61));
        frames.record(stream, 64, at(61) + 0.033);
        frames.record(stream, 65, at(61) + 0.083);
        frames.record(stream, 62, at(61) + 0.090);
        frames.restart();
        frames.record(stream, 66, 3.0);
        frames.record(frames.stream(), 1, 4.0);
        frames.record(frames.stream(), 2, 4.017);
        intervals.swap(&mut frames);
        let summary = intervals.report(7, None::<&mut io::Sink>).unwrap().unwrap();
        println!("{summary}");
        assert_eq!(
            summary,
            "viewer_intervals viewer_id=7 n=3 late=4 overflow=0 p50_ms=33.000 p95_ms=50.000 \
             p99_ms=50.000 max_ms=50.000 over_33_ms=1 over_50_ms=0"
        );
    }

    #[test]
    fn display_jsonl_reports_direct_display_and_present_stats() {
        let mut buf = Vec::new();
        let snap = super::super::PresentLatencySnapshot {
            p50_us: Some(2550),
            p95_us: Some(4100),
            max_us: Some(5990),
            samples: 240,
            comp_skipped: 0,
        };
        write_display_jsonl(
            &mut buf,
            1_234_567_890,
            42,
            true,
            true,
            true,
            true,
            true,
            4.5,
            16.0,
            true,
            0,
            2,
            false,
            true,
            Some(snap),
        )
        .unwrap();
        let line = String::from_utf8(buf).unwrap();
        assert_eq!(
            line.trim(),
            r#"{"event":"viewer_display","t_mono_ns":1234567890,"viewer_id":42,"direct_display_ready":true,"fullscreen":true,"metal_active":true,"opaque":true,"edr_active":true,"edr_headroom":4.50,"edr_potential":16.00,"scale_1to1":true,"visible_overlays":0,"drawables":2,"vsync":false,"metal_cursor":true,"present_p50_us":2550,"present_p95_us":4100,"present_max_us":5990,"present_samples":240,"comp_skipped":0}"#
        );
    }
}
