//! Reading GravityMark's `-times` file: streams untrusted rows under a hard byte cap, skips
//! zero-delta rows, and computes mean FPS, typical (median-delta) FPS and 1% low FPS.

use std::io::Read;

/// Largest times file accepted (64 MiB), matching the untrusted-input cap.
pub(crate) const MAX_TIMES_BYTES: usize = 64 * 1024 * 1024;
/// One line in a times file holds four short numbers; anything past this is malformed.
const MAX_TIMES_LINE_BYTES: usize = 4096;
const READ_CHUNK_BYTES: usize = 16 * 1024;

/// Frame-rate statistics derived from a GravityMark `-times` file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TimesStats {
    pub fps: f32,
    pub median_fps: f32,
    pub low_fps: f32,
}

fn parse_non_negative_f64(token: &str) -> Result<f64, String> {
    if token.starts_with('-') {
        return Err("GravityMark times file has a negative value".to_owned());
    }
    let value: f64 = token.parse().map_err(|_| "GravityMark times file has a malformed number".to_owned())?;
    if !value.is_finite() || value < 0.0 {
        return Err("GravityMark times file has a non-finite value".to_owned());
    }
    Ok(value)
}

fn parse_times_line(raw: &[u8], deltas: &mut Vec<f64>) -> Result<(), String> {
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let text = std::str::from_utf8(raw).map_err(|_| "GravityMark times file is not UTF-8".to_owned())?;
    if text.chars().any(|ch| ch.is_control() && ch != '\t') {
        return Err("GravityMark times file contains control characters".to_owned());
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let mut cols = trimmed.split_ascii_whitespace();
    let (Some(c0), Some(c1), Some(c2), Some(c3), None) =
        (cols.next(), cols.next(), cols.next(), cols.next(), cols.next())
    else {
        return Err("GravityMark times file row does not have four columns".to_owned());
    };
    let index = c0.strip_suffix(':').unwrap_or(c0);
    index.parse::<u64>().map_err(|_| "GravityMark times file has an invalid index".to_owned())?;
    parse_non_negative_f64(c1)?;
    let delta = parse_non_negative_f64(c2)?;
    c3.parse::<u64>().map_err(|_| "GravityMark times file has an invalid pass".to_owned())?;
    if delta > 0.0 {
        deltas.push(delta);
    }
    Ok(())
}

fn median_delta(deltas: &mut [f64]) -> f64 {
    let n = deltas.len();
    let mid = n / 2;
    let right = *deltas.select_nth_unstable_by(mid, f64::total_cmp).1;
    if n.is_multiple_of(2) {
        // After partitioning at `mid`, every item before `mid` is `<= right`, so the other middle
        // delta is the largest value in that prefix.
        let left = deltas[..mid].iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (left + right) / 2.0
    } else {
        right
    }
}

fn times_stats(deltas: &mut [f64]) -> Result<TimesStats, String> {
    let n = deltas.len();
    if n == 0 {
        return Err("GravityMark times file has no frame times".to_owned());
    }
    let sum: f64 = deltas.iter().sum();
    if !sum.is_finite() || sum <= 0.0 {
        return Err("GravityMark times file has invalid frame times".to_owned());
    }
    let fps = n as f64 / sum;

    let med = median_delta(deltas);
    if !med.is_finite() || med <= 0.0 {
        return Err("GravityMark times file has an invalid median frame time".to_owned());
    }
    let median_fps = 1.0 / med;

    let k = (n / 100).max(1);
    let start = n - k;
    deltas.select_nth_unstable_by(start, f64::total_cmp);
    let slow_sum: f64 = deltas[start..].iter().sum();
    if !slow_sum.is_finite() || slow_sum <= 0.0 {
        return Err("GravityMark times file has invalid slow frame times".to_owned());
    }
    let low_fps = k as f64 / slow_sum;

    let (fps, median_fps, low_fps) = (fps as f32, median_fps as f32, low_fps as f32);
    if !fps.is_finite()
        || fps <= 0.0
        || !median_fps.is_finite()
        || median_fps <= 0.0
        || !low_fps.is_finite()
        || low_fps <= 0.0
    {
        return Err("GravityMark times file produced an invalid frame rate".to_owned());
    }
    Ok(TimesStats { fps, median_fps, low_fps })
}

/// Reads and summarizes a GravityMark `-times` stream, refusing inputs past `max_bytes`.
pub(crate) fn parse_times_capped<R: Read>(mut reader: R, max_bytes: usize) -> Result<TimesStats, String> {
    let mut buf = [0u8; READ_CHUNK_BYTES];
    let mut line = Vec::new();
    let mut deltas = Vec::new();
    let mut total = 0usize;

    loop {
        let read = reader.read(&mut buf).map_err(|why| format!("could not read times file: {why}"))?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read);
        if total > max_bytes {
            return Err("GravityMark times file exceeds the 64 MiB limit".to_owned());
        }
        let mut rest = &buf[..read];
        while let Some(pos) = rest.iter().position(|&byte| byte == b'\n') {
            let part = &rest[..pos];
            if line.len() + part.len() > MAX_TIMES_LINE_BYTES {
                return Err("GravityMark times file has an overly long line".to_owned());
            }
            if line.is_empty() {
                parse_times_line(part, &mut deltas)?;
            } else {
                line.extend_from_slice(part);
                parse_times_line(&line, &mut deltas)?;
                line.clear();
            }
            rest = &rest[pos + 1..];
        }
        if line.len() + rest.len() > MAX_TIMES_LINE_BYTES {
            return Err("GravityMark times file has an overly long line".to_owned());
        }
        line.extend_from_slice(rest);
    }
    if !line.is_empty() {
        parse_times_line(&line, &mut deltas)?;
    }
    times_stats(&mut deltas)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn literal_times_lines_parse_with_and_without_colon() {
        // Literal lines from a real GravityMark -times file: row 0 has zero delta, leaving n = 4
        // measured deltas (sorted: 0.000243, 0.080517, 0.110878, 0.184080; sum = 0.375718 s), so
        // fps = 4 / 0.375718, median = 1 / ((0.080517 + 0.110878) / 2), 1% low = 1 / 0.184080.
        let literal = "\
      0:     1.009442  0.000000  0
      1:     1.009685  0.000243  0
      2:     1.120563  0.110878  0
      3:     1.304643  0.184080  0
   2084:   168.298772  0.080517  5
";
        let expected_fps = (4.0 / 0.375_718f64) as f32;
        let expected_median = (1.0 / ((0.080_517f64 + 0.110_878f64) / 2.0)) as f32;
        let expected_low = (1.0 / 0.184_080f64) as f32;

        let stats = parse_times_capped(literal.as_bytes(), MAX_TIMES_BYTES).unwrap();
        assert!((stats.fps - expected_fps).abs() < 1e-4, "fps={} expected={expected_fps}", stats.fps);
        assert!(
            (stats.median_fps - expected_median).abs() < 1e-4,
            "median={} expected={expected_median}",
            stats.median_fps
        );
        assert!((stats.low_fps - expected_low).abs() < 1e-4, "low={} expected={expected_low}", stats.low_fps);

        let plain = literal.replace(':', "");
        assert_eq!(parse_times_capped(plain.as_bytes(), MAX_TIMES_BYTES).unwrap(), stats);
    }

    #[test]
    fn median_fps_handles_odd_even_single_and_zero_delta_rows() {
        // Made-up frame times: odd count (5 rows after dropping two zero-delta rows).
        // Sorted deltas: 0.01, 0.01, 0.02, 0.04, 0.10 -> median delta = 0.02 -> 50 FPS.
        let odd = "\
0: 0.00 0.00 0
1: 0.10 0.10 0
2: 0.11 0.01 0
3: 0.11 0.00 0
4: 0.15 0.04 0
5: 0.16 0.01 0
6: 0.18 0.02 0
";
        let stats = parse_times_capped(odd.as_bytes(), MAX_TIMES_BYTES).unwrap();
        assert!((stats.median_fps - 50.0).abs() < 1e-4, "odd median={}", stats.median_fps);
        assert!((stats.fps - (5.0 / 0.18)).abs() < 1e-3, "odd fps={}", stats.fps);

        // Made-up even count (2 rows): deltas 0.01 and 0.03 -> mean of middle two = 0.02 -> 50 FPS.
        let even = "0: 0.0 0.0 0\n1: 0.03 0.03 0\n2: 0.04 0.01 0\n";
        let stats = parse_times_capped(even.as_bytes(), MAX_TIMES_BYTES).unwrap();
        assert!((stats.median_fps - 50.0).abs() < 1e-4, "even median={}", stats.median_fps);

        // Made-up single measured row: delta 0.05 -> 20 FPS for mean, median and 1% low.
        let single = "0: 0.0 0.0 0\n1: 0.05 0.05 0\n";
        let stats = parse_times_capped(single.as_bytes(), MAX_TIMES_BYTES).unwrap();
        assert!((stats.fps - 20.0).abs() < 1e-4);
        assert!((stats.median_fps - 20.0).abs() < 1e-4);
        assert!((stats.low_fps - 20.0).abs() < 1e-4);
    }

    #[test]
    fn times_file_skips_zero_rows_and_computes_fps_median_and_low() {
        // Made-up frame times: one zero-delta row plus 100 measured rows (99 at 10 ms, 1 at 110 ms).
        let mut text = String::from("0: 0.000000 0.000000 0\n");
        let mut t = 0.0f64;
        for i in 1..=100u32 {
            let delta = if i == 50 { 0.11 } else { 0.01 };
            t += delta;
            text.push_str(&format!("{i}: {t:.6} {delta:.6} 0\n"));
        }
        let stats = parse_times_capped(text.as_bytes(), MAX_TIMES_BYTES).unwrap();
        assert!((stats.fps - (100.0 / 1.1)).abs() < 0.01, "fps={}", stats.fps);
        assert!((stats.median_fps - 100.0).abs() < 0.01, "median={}", stats.median_fps);
        assert!((stats.low_fps - (1.0 / 0.11)).abs() < 0.01, "low={}", stats.low_fps);
    }

    #[test]
    fn broken_times_files_are_refused() {
        // Made-up malformed, header-only, negative, NaN and infinite inputs.
        for bad in [
            "",
            "0: 0.0 0.0 0\n",
            "index time delta pass\n1 0.1 0.1 0\n",
            ": 0.1 0.1 0\n",
            "1:: 0.1 0.1 0\n",
            "not a times file\n",
            "1 0.1 0.1\n",
            "1 0.1 -0.01 0\n",
            "1 0.1 NaN 0\n",
            "1 0.1 inf 0\n",
            "1 -0.1 0.01 0\n",
        ] {
            assert!(parse_times_capped(bad.as_bytes(), MAX_TIMES_BYTES).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn giant_times_stream_stops_at_cap() {
        // Virtual stream of made-up valid rows larger than 64 MiB.
        struct Repeating {
            chunk: Vec<u8>,
            sent: usize,
        }
        impl Read for Repeating {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let n = out.len().min(self.chunk.len());
                out[..n].copy_from_slice(&self.chunk[..n]);
                self.sent += n;
                Ok(n)
            }
        }
        let line = format!("1 0.01 0.01 0{}\n", " ".repeat(1000));
        let mut reader = Repeating { chunk: line.repeat(16).into_bytes(), sent: 0 };
        let err = parse_times_capped(&mut reader, MAX_TIMES_BYTES).unwrap_err();
        assert!(err.contains("64 MiB"), "{err}");
        assert!(reader.sent <= MAX_TIMES_BYTES + READ_CHUNK_BYTES, "sent={}", reader.sent);
    }
}
