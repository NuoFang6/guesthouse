// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! One display contract for machine settings, startup arguments and live changes.
pub const MAX_MODES: usize = 16;
pub const MOST_PIXELS: (u32, u32) = (5120, 2880);
pub const MAX_REFRESH_HZ: u16 = 240;

pub fn parse(text: &str) -> Option<(u16, u16, u16)> {
    let number = |part: &str| {
        (part.len() <= 5 && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse::<u16>().ok())
            .flatten()
    };
    let (size, hz) = text.split_once('@')?;
    let (w, h) = size.split_once('x')?;
    let (w, h, hz) = (number(w)?, number(h)?, number(hz)?);
    ((320..=MOST_PIXELS.0).contains(&u32::from(w))
        && (200..=MOST_PIXELS.1).contains(&u32::from(h))
        && (1..=MAX_REFRESH_HZ).contains(&hz))
    .then_some((w, h, hz))
}
