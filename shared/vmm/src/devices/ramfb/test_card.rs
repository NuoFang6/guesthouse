// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The graphics card that the tests draw on: Windows' own renderer in software, which every PC has. The PC's own
//! card draws the screen of whoever runs them, and may be at work for something else.
//!
//! `GUESTHOUSE_GPU_CARD=amd` has them use a real one too, by any part of its name.

use std::io::{self, Write};
use std::sync::Once;

use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1};

const WANTED: &str = "GUESTHOUSE_GPU_CARD";

/// Of `cards`, those that tests may use.
pub(crate) fn keep_allowed(cards: &mut Vec<(DXGI_ADAPTER_DESC1, IDXGIAdapter1)>) -> io::Result<()> {
    let wanted = wanted();
    if wanted.is_none() {
        static ONCE: Once = Once::new();
        // Not by `eprintln`, which nobody sees of a test that passes.
        ONCE.call_once(|| {
            let what = format!("not tried on a real graphics card: {WANTED} names none\n");
            let _ = io::stderr().write_all(what.as_bytes());
        });
    }
    cards.retain(|(desc, _)| is_allowed(&name(desc), is_software(desc), wanted.as_deref()));
    if wanted.is_some() && cards.iter().all(|(desc, _)| is_software(desc)) {
        return Err(io::Error::other(format!("{WANTED} names a card that this PC doesn't have")));
    }
    Ok(())
}

/// To be asked before anything is made on a card, however a test came by it. It also says which one that is.
pub(crate) fn check(card: &IDXGIAdapter1) -> io::Result<()> {
    // SAFETY: Windows writes nothing but what it returns.
    let desc = unsafe { card.GetDesc1() }?;
    let name = name(&desc);
    if !is_allowed(&name, is_software(&desc), wanted().as_deref()) {
        return Err(io::Error::other(format!("no test may use {name}: {WANTED} doesn't name it")));
    }
    eprintln!("a test draws on {name}");
    Ok(())
}

fn wanted() -> Option<String> {
    std::env::var(WANTED).ok().filter(|wanted| !wanted.is_empty())
}

fn is_software(desc: &DXGI_ADAPTER_DESC1) -> bool {
    desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0
}

fn name(desc: &DXGI_ADAPTER_DESC1) -> String {
    String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_string()
}

fn is_allowed(name: &str, software: bool, wanted: Option<&str>) -> bool {
    software || wanted.is_some_and(|wanted| name.to_lowercase().contains(&wanted.to_lowercase()))
}

#[test]
fn a_real_card_is_only_used_by_its_name() {
    let (amd, nvidia) = ("AMD Radeon(TM) Graphics", "NVIDIA GeForce RTX 5090");
    assert!(!is_allowed(amd, false, None) && !is_allowed(nvidia, false, None));
    assert!(is_allowed(amd, false, Some("amd")) && !is_allowed(nvidia, false, Some("amd")));
    for wanted in [None, Some("amd")] {
        assert!(is_allowed("Microsoft Basic Render Driver", true, wanted));
    }
}
