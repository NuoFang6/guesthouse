//! A windowless producer. The driver receives only opaque BGRA pixels, never text or fonts.
use super::collect::Collector;
use super::hud::{Claim, Corner};
use super::model::{FrameStats, Gpu, Layer, Program, Snapshot, bytes_text};
use super::page::scale_ms;
use fontdue::Font;
use std::time::Duration;

#[cfg(target_os = "linux")]
#[path = "overlay_linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "overlay_windows.rs"]
mod platform;

const WIDTH: usize = 288;
const HEIGHT: usize = 144;
const STRIDE: usize = WIDTH * 4;
const HEAD: usize = 32;
const HEARTBEAT: usize = 140;
const GRAPH_FRAMES: usize = 120;

pub fn run(corner: Corner, claim: Claim) -> Result<(), String> {
    let font = platform::font().ok_or("Could not load a font for the in-game overlay.")?;
    let mut collector = Collector::new(super::backend());
    let keys = platform::shortcut();
    let mut target = None;
    let mut sequence = 0u32;
    while !claim.asked_to_go() && !keys() {
        let snapshot = collector.look();
        let selected = collector.current(&snapshot).and_then(|program| {
            let feed = program.drawing()?;
            if program.desktop || program.frames.recent(snapshot.at_s, 10.0).is_empty() {
                return None;
            }
            let api = (1..=super::feed::API_LAST).find(|n| super::feed::api_of(*n) == Some(feed.api))?;
            Some(((program.pid, api), program))
        });
        if target.as_ref().map(|(key, _)| *key) != selected.map(|(key, _)| key) {
            target = None; // Drop the old writer and clear its heartbeat first.
            if let Some((key, _)) = selected {
                target = platform::Writer::open(key.0, key.1).map(|writer| (key, writer));
            }
        }
        if let (Some((_, writer)), Some((_, program))) = (&mut target, selected) {
            sequence = sequence.wrapping_add(2).max(2);
            let pixels = render(&font, program, &snapshot, corner, sequence);
            if !writer.publish(&pixels) {
                target = None;
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

fn load_font(path: impl AsRef<std::path::Path>) -> Option<Font> {
    Font::from_bytes(std::fs::read(path).ok()?, fontdue::FontSettings::default()).ok()
}

// The header is shared with kosm_monitor_overlay.h. Coordinates are always relative to the
// presented image, whose dimensions can change between publication and display.
fn pane(corner: Corner, sequence: u32) -> Vec<u8> {
    let mut bytes = vec![0; HEAD + STRIDE * HEIGHT];
    for (word, value) in bytes[..HEAD].as_chunks_mut::<4>().0.iter_mut().zip([
        sequence,
        0x31444c4f,
        1,
        corner.bits(),
        WIDTH as u32,
        HEIGHT as u32,
        STRIDE as u32,
        (HEIGHT * STRIDE) as u32,
    ]) {
        word.copy_from_slice(&value.to_le_bytes());
    }
    for pixel in bytes[HEAD..].as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&[26, 19, 13, 255]);
    }
    bytes
}

const SOFT: u32 = 0xbdcbd8;
const WHITE: u32 = 0xf6faff;
const MINT: u32 = 0x5ee0c8;

struct Canvas<'a> {
    font: &'a Font,
    pixels: &'a mut [u8],
}

impl Canvas<'_> {
    fn dot(&mut self, x: i32, y: i32, color: u32, alpha: u8) {
        if !(0..WIDTH as i32).contains(&x) || !(0..HEIGHT as i32).contains(&y) {
            return;
        }
        let at = y as usize * STRIDE + x as usize * 4;
        for (dst, src) in self.pixels[at..at + 3].iter_mut().zip(color.to_le_bytes()) {
            *dst =
                ((u16::from(src) * u16::from(alpha) + u16::from(*dst) * u16::from(255 - alpha)) / 255) as u8;
        }
    }

    fn text(&mut self, mut x: i32, baseline: i32, size: f32, color: u32, text: &str, end: i32) -> i32 {
        for ch in text.chars() {
            let (m, mask) = self.font.rasterize(ch, size);
            if x + m.xmin + m.width as i32 > end {
                break;
            }
            for (i, a) in mask.into_iter().enumerate() {
                let left = x + m.xmin;
                let top = baseline - m.ymin - m.height as i32;
                self.dot(left + (i % m.width) as i32, top + (i / m.width) as i32, color, a);
            }
            x += m.advance_width.round() as i32;
        }
        x
    }

    fn graph(&mut self, times: &[f32]) {
        let scale = scale_ms(times);
        for x in 12..276 {
            for y in [70, 91, 112] {
                self.dot(x, y, SOFT, 45);
            }
        }
        self.text(12, 65, 10.0, SOFT, &format!("{scale:.1} ms"), 100);
        let mut last: Option<(i32, i32)> = None;
        for (i, ms) in times.iter().enumerate() {
            let x = 12 + ((GRAPH_FRAMES - times.len() + i) * 262 / (GRAPH_FRAMES - 1)) as i32;
            let y = 112 - (42.0 * (ms / scale).clamp(0.0, 1.0)).round() as i32;
            if let Some((x0, y0)) = last {
                let steps = (x - x0).max(i32::abs(y - y0));
                for k in 0..=steps {
                    let px = x0 + (x - x0) * k / steps;
                    let py = y0 + (y - y0) * k / steps;
                    self.dot(px, py, MINT, 255);
                    self.dot(px, py + 1, MINT, 160);
                }
            }
            last = Some((x, y));
        }
    }
}

fn render(font: &Font, program: &Program, snapshot: &Snapshot, corner: Corner, sequence: u32) -> Vec<u8> {
    let mut bytes = pane(corner, sequence);
    let mut c = Canvas { font, pixels: &mut bytes[HEAD..] };
    let api = if program.layers.contains(&Layer::Zink) {
        "OpenGL / Zink"
    } else {
        program.drawing().map_or("", |feed| feed.api.label())
    };
    c.text(12, 19, 13.0, WHITE, &program.name, 176);
    c.text(183, 19, 12.0, MINT, api, 284);
    let recent = FrameStats::of(&program.frames.recent(snapshot.at_s, 1.0));
    let longer = FrameStats::of(&program.frames.recent(snapshot.at_s, 10.0));
    let rate = recent.map_or_else(|| "–".to_owned(), |stats| format!("{:.0}", stats.fps));
    let x = c.text(11, 48, 27.0, WHITE, &rate, 102);
    c.text(x + 5, 47, 12.0, SOFT, "FPS", 140);
    if let (Some(short), Some(long)) = (recent, longer) {
        let line = format!("{:.1} ms  ·  1% low {:.0}", short.mean_ms, long.low1_fps);
        c.text(135, 47, 12.0, WHITE, &line, 283);
    }
    c.graph(&program.frames.last(GRAPH_FRAMES));
    let cpu = program.cpu_percent.map_or("–".to_owned(), |v| format!("{v:.0}%"));
    let ram = program.memory_bytes.map_or("–".to_owned(), bytes_text);
    let gpu = match snapshot.gpu {
        Some(Gpu::Busy(v)) => format!("{v:.0}%"),
        _ => "–".to_owned(),
    };
    for (x, label, value) in [(12, "CPU", cpu), (92, "RAM", ram), (210, "GPU", gpu)] {
        let end = c.text(x, 133, 12.0, SOFT, label, 280);
        c.text(end + 5, 133, 12.0, WHITE, &value, 282);
    }
    bytes
}
