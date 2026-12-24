// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Media Foundation reads a film here that this test made up, by the same way as it reads a camera. No camera is
//! opened.

use super::*;
use crate::picture::for_guest;
use kosm_bus_host::camera::{HEIGHT, WIDTH, made_up};
use windows::Win32::Media::MediaFoundation::MFCreateSourceReaderFromURL;
use windows::core::HSTRING;

fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    [&name[..], &(data.len() as u32).to_le_bytes(), data].concat()
}

fn numbers(list: &[u32]) -> Vec<u8> {
    list.iter().flat_map(|n| n.to_le_bytes()).collect()
}

/// An AVI file with these pictures as they are, ten a second.
fn film(pictures: &[Vec<u8>]) -> Vec<u8> {
    let (width, height, size) = (WIDTH as u32, HEIGHT as u32, pictures[0].len() as u32);
    let count = pictures.len() as u32;
    let main = numbers(&[100_000, size * 10, 0, 0x10, count, 0, 1, size, width, height, 0, 0, 0, 0]);
    let stream = [&b"vidsYUY2"[..], &numbers(&[0, 0, 0, 1, 10, 0, count, size, u32::MAX, 0, 0, 0])].concat();
    let layout = numbers(&[40, width, height, 1 | 16 << 16, u32::from_le_bytes(*b"YUY2"), size, 0, 0, 0, 0]);
    let streams = [&b"strl"[..], &chunk(b"strh", &stream), &chunk(b"strf", &layout)].concat();
    let header = [&b"hdrl"[..], &chunk(b"avih", &main), &chunk(b"LIST", &streams)].concat();
    let (mut film, mut index) = (b"movi".to_vec(), Vec::new());
    for picture in pictures {
        index.extend([&b"00db"[..], &numbers(&[0x10, film.len() as u32, size])].concat());
        film.extend(chunk(b"00db", picture));
    }
    let all = [&b"AVI "[..], &chunk(b"LIST", &header), &chunk(b"LIST", &film), &chunk(b"idx1", &index)];
    chunk(b"RIFF", &all.concat())
}

/// Whether a library that makes devices of graphics cards is in this process.
fn has_graphics() -> bool {
    windows_core::link!("kernel32.dll" "system" fn GetModuleHandleW(name: PCWSTR) -> *mut core::ffi::c_void);
    // SAFETY: the names end in a zero. This only asks.
    [w!("d3d9.dll"), w!("d3d11.dll"), w!("d3d12.dll")]
        .iter()
        .any(|name| unsafe { !GetModuleHandleW(*name).is_null() })
}

fn next(pictures: &mut Pictures) -> std::result::Result<Raw, String> {
    for _ in 0..100 {
        if let Some(raw) = pictures.next(Duration::from_millis(100))? {
            return Ok(raw);
        }
    }
    panic!("no picture came");
}

#[test]
fn media_foundation_gives_the_pictures_of_a_source_until_its_end() {
    if let Err(error) = load() {
        eprintln!("skipped: {}", in_words(error));
        return;
    }
    let made: Vec<_> = (1..=3).map(made_up).collect();
    let file = std::env::temp_dir().join(format!("guesthouse-test-camera-{}.avi", std::process::id()));
    std::fs::write(&file, film(&made)).unwrap();

    let media = Media::new().unwrap();
    let inbox = Arc::<Inbox>::default();
    let attributes = Pictures::attributes(&inbox).unwrap();
    // SAFETY: the name and the attributes live through the call.
    let reader = unsafe { MFCreateSourceReaderFromURL(&HSTRING::from(&*file), &attributes) }.unwrap();
    drop(attributes);
    let mut pictures = Pictures::of(media, reader, None, inbox).unwrap();
    for picture in &made {
        let raw = next(&mut pictures).unwrap();
        assert_eq!((raw.format.width, raw.format.height), (WIDTH, HEIGHT));
        assert!(for_guest(&raw.format, &raw.bytes).unwrap() == *picture);
    }
    assert_eq!(next(&mut pictures).unwrap_err(), "it has no more pictures");
    drop(pictures);
    assert!(!has_graphics(), "it takes pictures as they are, for which it needs no graphics card");
    std::fs::remove_file(&file).unwrap();
}

#[test]
fn the_guests_own_size_is_taken_before_a_larger_and_that_before_a_smaller_one() {
    let kind = |width, height, a_second| {
        (preference(&Format::new(Layout::Nv12, width, height, None).unwrap(), a_second), (width, a_second))
    };
    let mut kinds = vec![
        kind(1920, 1080, 5),
        kind(320, 240, 30),
        kind(640, 480, 5),
        kind(1920, 1080, 30),
        kind(640, 480, 30),
        kind(1280, 720, 30),
        kind(640, 480, 15),
    ];
    kinds.sort_by(|(one, _), (other, _)| one.cmp(other));
    let order: Vec<_> = kinds.into_iter().map(|(_, kind)| kind).collect();
    assert_eq!(order[..5], [(640, 15), (640, 30), (1280, 30), (1920, 30), (320, 30)]);
}
