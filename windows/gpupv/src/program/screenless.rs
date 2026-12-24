//! What a guest hears of flips and of the card's capabilities.
//!
//! The guest's card has no screen, and this PC's may have one. So these answers of this PC's aren't for the guest. It
//! gets those of a Linux host. The log has both.
//!
//! The capabilities can also be asked with two other numbers, which a Linux host refuses. Here those get the same
//! answer.

use guesthouse_messages::Status;
use guesthouse_messages::adapter::flip_queue;
use guesthouse_messages::wire::put_u32;
use windows_sys::Wdk::Graphics::Direct3D as d3d;

use crate::vendor::Vendor;

/// Also about pictures and screens, and passed on as Windows answers them. Only the log has them here.
const PASSED_ON: [i32; 3] =
    [d3d::KMTQAITYPE_ADAPTERTYPE, d3d::KMTQAITYPE_WDDM_2_0_CAPS, d3d::KMTQAITYPE_WDDM_3_0_CAPS];

/// The answer for the guest, if this PC's isn't for it.
pub(super) fn answer(kind: i32, vendor: Vendor) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    match kind {
        d3d::KMTQAITYPE_FLIPQUEUEINFO => flip_queue(&mut out),
        d3d::KMTQAITYPE_DIRECTFLIP_SUPPORT => put_u32(&mut out, 0),
        d3d::KMTQAITYPE_WDDM_1_2_CAPS | d3d::KMTQAITYPE_WDDM_1_2_CAPS_RENDER => {
            let words = match vendor {
                Vendor::Amd => [0; 3],
                // Not yet tested here. A Linux host says this, as a real install reported it.
                Vendor::Nvidia => [400, 200, 0x1DF],
            };
            words.into_iter().for_each(|word| put_u32(&mut out, word));
        }
        d3d::KMTQAITYPE_WDDM_1_3_CAPS | d3d::KMTQAITYPE_WDDM_1_3_CAPS_RENDER => {
            let flags = match vendor {
                Vendor::Amd => 0,
                // Not yet tested here, as above.
                Vendor::Nvidia => 0x30,
            };
            put_u32(&mut out, flags);
        }
        _ => return None,
    }
    Some(out)
}

/// What the log says of a question about pictures and screens. The answers are Windows' own numbers and flags.
pub(super) fn in_words(kind: i32, status: Status, this_pcs: &[u8], guests: Option<&[u8]>) -> Option<String> {
    if guests.is_none() && !PASSED_ON.contains(&kind) {
        return None;
    }
    // After a failure the bytes are still the guest's.
    let this_pcs = if (status.0 as i32) < 0 { "nothing".into() } else { numbers(this_pcs) };
    let guests = guests.map_or("the same".into(), numbers);
    Some(format!(
        "question {kind}, about how a picture gets to the screen: this PC says {this_pcs} ({:#x}), and the guest \
         gets {guests}",
        status.0
    ))
}

fn numbers(bytes: &[u8]) -> String {
    let words = bytes.as_chunks::<4>().0.iter().map(|word| format!("{:#x}", u32::from_le_bytes(*word)));
    words.collect::<Vec<_>>().join(" ")
}
